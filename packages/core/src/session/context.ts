export * as SessionContext from "./context.js"

import type { Message, ToolDefinition } from "@opencode/ai/effect"
import { Model } from "../model.js"
import { Permission } from "../permission.js"
import { Context, Effect, Layer } from "effect"
import { Agent } from "../agent.js"
import type { SessionRequestKind } from "@opencode/plugin/effect/session"
import { CodeModeAgents } from "../codemode/agents.js"
import { CodeModeApi } from "../codemode/api.js"
import { CodeModeFile } from "../codemode/file.js"
import { CodeModeInstructions } from "../codemode/instructions.js"
import { CodeModeRepl } from "../codemode/repl.js"
import { CodeModeTool } from "../codemode/tool.js"
import { BlobStore } from "../blob-store.js"
import { Config } from "../config.js"
import { Database } from "../database/database.js"
import { Environment } from "../environment/index.js"
import { FileAccess } from "../file-access.js"
import { FileMutation } from "../file-mutation.js"
import { FileWrite } from "../file-write.js"
import { Flag } from "../flag.js"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { InstructionDiscovery } from "../instruction-discovery.js"
import { Instructions } from "../instructions/index.js"
import { AgentInstructions } from "../instructions/agent.js"
import { InstructionBuiltIns } from "../instructions/builtins.js"
import { Location } from "../location.js"
import { MachineInstructions } from "../machine/instructions.js"
import { Environments } from "../environments.js"
import { McpInstructions } from "../mcp/instructions.js"
import { McpTool } from "../tool/mcp.js"
import { ReferenceInstructions } from "../reference/instructions.js"
import { SkillInstructions } from "../skill/instructions.js"
import { Tool } from "../tool.js"
import { modelTools } from "../tool/model-policy.js"
import { WebSearch } from "../websearch.js"
import { SessionCwd } from "./cwd.js"
import { SessionCwdInstructions } from "./cwd-instructions.js"
import { AgentNotFoundError } from "./error.js"
import { SessionHistory } from "./history.js"
import { InstructionEntry } from "./instruction-entry.js"
import { SessionMessage } from "./message.js"
import { SessionModelRequest } from "./model-request.js"
import { SessionRunnerModel } from "./runner/model.js"
import { SessionSchema } from "./schema.js"
import { SessionStore } from "./store.js"
import { ThinkingSignature } from "./thinking-signature.js"
import { SessionBlob } from "./blob.js"
import type { AttachmentPaths } from "./runner/to-llm-message.js"
import { SubagentDepth } from "./subagent-depth.js"
import { SessionSystemPrompt } from "./system-prompt.js"

export interface Selection {
  readonly session: SessionSchema.Info
  readonly agent: Agent.Selection & { readonly info: Agent.Info }
  readonly instructions: Instructions.List
  readonly tools: Tool.Snapshot
  /**
   * Tools offered partway through the conversation, after the history a side thread copied, instead of in the leading
   * tool list, so the thread keeps the main session's cached prompt prefix. They still run through `tools`.
   */
  readonly added?: ReadonlyArray<ToolDefinition>
  readonly replModeKey?: string
}

export interface Loaded {
  readonly session: SessionSchema.Info
  readonly agent: Agent.Selection & { readonly info: Agent.Info }
  readonly model: SessionRunnerModel.Resolved
  readonly initial: ReadonlyArray<Instructions.Rendered>
  readonly messages: ReadonlyArray<SessionMessage.Info>
  /** Stored sequence numbers by message ID, for anchoring in-place tool updates. */
  readonly messageSeqs?: ReadonlyMap<string, number>
  readonly tools: Tool.Snapshot
  readonly added?: ReadonlyArray<ToolDefinition>
  /** Where pasted attachments are stored, for the request to name; paired with `messages` by `SessionContext`. */
  readonly attachmentPaths: AttachmentPaths | undefined
}

/**
 * Resolves model-request state in two phases: `select` fixes the Session,
 * agent, instruction sources, and tool snapshot; `load` adds the model and
 * active history for that selection. Auxiliary operations resolve only the
 * capabilities they need; request preparation stays separate from selection.
 */
export interface Interface {
  /** Selects the Session, agent, instructions, and tools used by subsequent work. */
  readonly select: (sessionID: SessionSchema.ID) => Effect.Effect<Selection, AgentNotFoundError>
  /** Replay a primary checkpoint without tool or instruction preflight. A skipped native checkpoint returns undefined. */
  readonly replay: (
    sessionID: SessionSchema.ID,
    checkpoint: SessionMessage.ID,
  ) => Effect.Effect<ReadonlyArray<Message> | undefined, AgentNotFoundError | SessionRunnerModel.Error>
  /** Resolves the model and active history for that selection. */
  readonly load: (selection: Selection) => Effect.Effect<Loaded, SessionRunnerModel.Error>
  /**
   * Resolves the model and settled history without admitting instruction updates, keeping `messages`, `messageSeqs`,
   * and `attachmentPaths` paired from one decode so callers share a cacheable prefix with `load`.
   */
  readonly preview: (
    selection: Selection,
    kind: "compaction" | "generate",
  ) => Effect.Effect<
    { readonly loaded: Loaded; readonly instructionUpdate: string },
    SessionRunnerModel.Error | Instructions.InitializationBlocked
  >
  /** Re-reads `loaded`'s messages from the warm runner history cache, refreshing `messageSeqs` and `attachmentPaths`. */
  readonly refresh: (loaded: Loaded) => Effect.Effect<Loaded>
  readonly resolveModel: (
    session: SessionSchema.Info,
    request: { readonly kind: SessionRequestKind; readonly agent: Agent.ID },
  ) => Effect.Effect<SessionRunnerModel.Resolved, SessionRunnerModel.Error>
  /** Selects auxiliary title capabilities without instruction or tool preflight. */
  readonly selectTitle: (session: SessionSchema.Info) => Effect.Effect<
    | {
        readonly agent: Agent.Info
        readonly primary: SessionRunnerModel.Resolved | undefined
        readonly selected: SessionRunnerModel.Resolved
      }
    | undefined
  >
  readonly request: SessionModelRequest.Interface
}

/** Location-scoped model-context loader for durable Session Steps. */
export class Service extends Context.Service<Service, Interface>()("@opencode/SessionContext") {}

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const agents = yield* Agent.Service
    const builtins = yield* InstructionBuiltIns.Service
    const model = yield* Model.Service
    const db = (yield* Database.Service).db
    const discovery = yield* InstructionDiscovery.Service
    const entries = yield* InstructionEntry.Service
    const flags = yield* Flag.Service
    const blobs = yield* BlobStore.Service
    const config = yield* Config.Service
    const environment = yield* Environment.Service
    const location = yield* Location.Service
    const sessionCwd = yield* SessionCwd.make
    const cwdInstructions = yield* SessionCwdInstructions.Service
    const machineInstructions = yield* MachineInstructions.Service
    const mcpInstructions = yield* McpInstructions.Service
    const mcpTools = yield* McpTool.Service
    const models = yield* SessionRunnerModel.Service
    const request = yield* SessionModelRequest.Service
    const referenceInstructions = yield* ReferenceInstructions.Service
    const skillInstructions = yield* SkillInstructions.Service
    const store = yield* SessionStore.Service
    const registry = yield* Tool.Service
    const services = yield* CodeModeTool.services
    const api = yield* CodeModeApi.Service
    const agentRunner = yield* CodeModeAgents.Service
    const websearch = yield* WebSearch.Service
    const signatures = yield* ThinkingSignature.Service

    const resolveModel = (
      session: SessionSchema.Info,
      request: { readonly kind: SessionRequestKind; readonly agent: Agent.ID },
    ) => models.resolve(session, model.available, request).pipe(Effect.map(signatures.apply))

    const selectTitle = Effect.fn("SessionContext.selectTitle")(function* (session: SessionSchema.Info) {
      const agent = yield* agents.get(Agent.ID.make("title"))
      if (!agent) return
      // Never use persistent reasoning just to generate a session title.
      const titleSession =
        session.model?.variant === "persistent"
          ? { ...session, model: Model.Ref.make({ id: session.model.id, providerID: session.model.providerID }) }
          : session
      const primary = yield* resolveModel(titleSession, { kind: "title", agent: agent.id }).pipe(
        Effect.orElseSucceed(() => undefined),
      )
      const candidate = yield* Effect.gen(function* () {
        if (agent.model) {
          const info = yield* model.get(agent.model.providerID, agent.model.id)
          return info && { info, variant: agent.model.variant ?? minimalVariant(info) }
        }
        if (!primary) return
        const small = yield* model.small(primary.ref.providerID)
        if (small) return { info: small, variant: minimalVariant(small) }
        // Without a lower variant, the primary model at its selected variant is already the fallback.
        const info = yield* model.get(primary.ref.providerID, primary.ref.id)
        const variant = info && lowerVariant(info, primary.ref.variant)
        return variant && { info, variant }
      })
      const preferred =
        candidate &&
        (yield* resolveModel(
          {
            ...session,
            model: Model.Ref.make({
              providerID: candidate.info.providerID,
              id: candidate.info.id,
              ...(candidate.variant ? { variant: candidate.variant } : {}),
            }),
          },
          { kind: "title", agent: agent.id },
        ).pipe(Effect.orElseSucceed(() => undefined)))
      const selected = preferred ?? primary
      if (!selected) return
      return { agent, primary, selected }
    })

    const selectSession = Effect.fnUntraced(function* (sessionID: SessionSchema.ID) {
      const session = yield* store.get(sessionID)
      if (!session) return yield* Effect.die(new Error(`Session not found: ${sessionID}`))
      if (session.location.directory !== location.directory || session.location.workspaceID !== location.workspaceID)
        return yield* Effect.interrupt
      return session
    })

    const selectAgent = Effect.fnUntraced(function* (session: SessionSchema.Info) {
      const agent = yield* agents.select(session.agent)
      if (!agent.info) return yield* new AgentNotFoundError({ sessionID: session.id, agent: session.agent ?? agent.id })
      return { ...agent, info: agent.info }
    })

    const select = Effect.fn("SessionContext.select")(function* (sessionID: SessionSchema.ID) {
      const session = yield* selectSession(sessionID)
      yield* mcpTools.flush
      const agent = yield* selectAgent(session)
      // Session permissions narrow discovery the same way they narrow the tool snapshot.
      const policy = Permission.Policy.fromRules(agent.info.permissions, session.permissions ?? [])
      const [selected, hasWebSearch, replFlag, agentsFlag, agentsImplementation] = yield* Effect.all(
        [
          models.select(session, model.available).pipe(Effect.orElseSucceed(() => undefined)),
          websearch.available(),
          flags.enabled("codemode_repl"),
          flags.enabled("codemode_agents"),
          agentRunner.current,
        ],
        { concurrency: "unbounded" },
      )
      // The flag alone isn't enough: the plugin that runs agent() registers only if it was on at startup.
      const codeModeAgents = agentsFlag && agentsImplementation !== undefined
      const fallbackRef = session.model ?? agent.info.model
      const policyModel = selected?.info ?? (fallbackRef && Model.Info.default(fallbackRef.providerID, fallbackRef.id))
      const full = (yield* flags.fullCodeMode(policyModel)) && Tool.codeModeAvailable(policy)
      const mode = {
        full,
        agents: codeModeAgents,
        ...(full && replFlag ? { repl: true, ...(session.parentID !== undefined ? { subagent: true } : {}) } : {}),
      }
      const side = !!session.fork && (yield* store.sideParent(sessionID)) !== undefined
      const available = modelTools({ model: policyModel, websearch: hasWebSearch, fullCodeMode: mode.full, side })
      const delegate =
        !Permission.Policy.isActionDenied(policy, "subagent") &&
        (yield* SubagentDepth.reached(session, store, config)) === undefined
      if (!delegate) available.hidden.add("subagent")
      const snapshot = yield* registry.snapshot(policy, {
        mode,
        services,
        // `opencode://` reaches this server's own API, which a confined workspace environment must not.
        api: Context.make(
          CodeModeApi.Service,
          environment.id === Environment.localID ? api : CodeModeApi.unavailable,
        ).pipe(Context.add(Location.Service, location)),
        agents: agentRunner,
        // An agent that can't run `execute` keeps every tool direct, so give it the flag-off policy.
        tools: available,
      })
      const added = side ? snapshot.definitions.filter((definition) => definition.name === "handoff") : []
      const tools =
        added.length === 0
          ? snapshot
          : { ...snapshot, definitions: snapshot.definitions.filter((definition) => !added.includes(definition)) }
      const cwd = yield* sessionCwd.current(session.id)
      const loaded = yield* Effect.all(
        {
          builtins: builtins.load({ cwd: cwd && SessionCwd.describe(cwd, environment.id) }),
          cwd: cwdInstructions.load(cwd, session.id),
          discovery: discovery.load(),
          skills: skillInstructions.load(policy),
          references: referenceInstructions.load(),
          mcp: mcpInstructions.load(tools),
          machines: machineInstructions.load(),
          entries: entries.load(sessionID),
        },
        { concurrency: "unbounded" },
      )
      return {
        session,
        agent,
        // Ordered from most to least shared across sessions so the baseline stays a reusable
        // prompt-cache prefix: user-level catalog and guidance, then project instructions, then
        // the date and environment, which vary by day and directory.
        instructions: Instructions.combine([
          SessionSystemPrompt.instructions(agent.info.system ? undefined : tools),
          CodeModeInstructions.make(tools.codeModeCatalog),
          CodeModeFile.instructions(mode.full && tools.codeModeCatalog !== undefined),
          CodeModeAgents.instructions(codeModeAgents && tools.codeModeCatalog !== undefined, delegate),
          loaded.mcp,
          loaded.references,
          loaded.skills,
          loaded.machines,
          loaded.discovery,
          loaded.builtins,
          loaded.cwd,
          loaded.entries,
          // Last: it changes whenever the user switches agents, so the sources above stay cached.
          AgentInstructions.make(agent.info),
        ]),
        tools,
        ...(added.length === 0 ? {} : { added }),
        ...(mode.repl === true ? { replModeKey: CodeModeRepl.modeKey(mode.agents) } : {}),
      }
    })

    const attachmentPaths = Effect.fn("SessionContext.attachmentPaths")(function* (
      messages: ReadonlyArray<SessionMessage.Info>,
    ) {
      if (!blobs.supported || !(yield* flags.enabled("media_blob"))) return undefined
      return SessionBlob.attachmentPaths(blobs, messages)
    })

    const fromEntries = Effect.fnUntraced(function* (
      entries: ReadonlyArray<{ readonly message: SessionMessage.Info; readonly seq: number }>,
    ) {
      const messages = entries.map((entry) => entry.message)
      return {
        messages,
        messageSeqs: new Map<string, number>(entries.map((entry) => [entry.message.id, entry.seq])),
        attachmentPaths: yield* attachmentPaths(messages),
      }
    })

    const primary = Effect.fnUntraced(function* (
      session: SessionSchema.Info,
      agent: Selection["agent"],
      instructions?: Instructions.List,
    ) {
      const model = yield* resolveModel(session, { kind: "primary", agent: agent.id })
      const history = yield* SessionHistory.entriesForRunner(db, session.id, instructions, model)
      return { model, initial: history.initial, ...(yield* fromEntries(history.entries)) }
    })

    const replay = Effect.fn("SessionContext.replay")(function* (
      sessionID: SessionSchema.ID,
      checkpoint: SessionMessage.ID,
    ) {
      const session = yield* selectSession(sessionID)
      const agent = yield* selectAgent(session)
      const loaded = yield* primary(session, agent)
      if (loaded.messages[0]?.id !== checkpoint) return
      return SessionModelRequest.replay(loaded).messages
    })

    const load = Effect.fn("SessionContext.load")(function* (selection: Selection) {
      return {
        session: selection.session,
        agent: selection.agent,
        tools: selection.tools,
        added: selection.added,
        ...(yield* primary(selection.session, selection.agent, selection.instructions)),
      }
    })

    const preview = Effect.fn("SessionContext.preview")(function* (
      selection: Selection,
      kind: "compaction" | "generate",
    ) {
      const model = yield* resolveModel(selection.session, { kind, agent: selection.agent.id })
      const history = yield* SessionHistory.preview(db, selection.session.id, selection.instructions, model)
      return {
        loaded: {
          session: selection.session,
          agent: selection.agent,
          tools: selection.tools,
          added: selection.added,
          model,
          initial: history.initial,
          messages: history.messages,
          messageSeqs: history.messageSeqs,
          attachmentPaths: yield* attachmentPaths(history.messages),
        },
        instructionUpdate: history.instructionUpdate,
      }
    })

    const refresh = Effect.fn("SessionContext.refresh")(function* (loaded: Loaded) {
      const history = yield* SessionHistory.entriesForRunner(db, loaded.session.id, undefined, loaded.model)
      return { ...loaded, ...(yield* fromEntries(history.entries)) }
    })

    return Service.of({ select, load, preview, refresh, replay, resolveModel, selectTitle, request })
  }),
)

/** Variant IDs that minimize reasoning output, in preference order. */
const MINIMAL_REASONING_VARIANTS = ["none", "minimal", "low"].map((id) => Model.VariantID.make(id))

const minimalVariant = (info: Model.Info) =>
  MINIMAL_REASONING_VARIANTS.find((id) => info.variants.some((item) => item.id === id))

/**
 * `none` and `minimal` always reduce reasoning. `low` can enable reasoning on a model whose default
 * does not reason, so it is only used when it ranks below the session's effective variant (falling
 * back to `info.experimental?.defaultVariant` when unset or `"default"`).
 */
const lowerVariant = (info: Model.Info, selected: Model.VariantID | undefined) => {
  const effective = selected === undefined || selected === "default" ? info.experimental?.defaultVariant : selected
  const rank = (id: Model.VariantID | undefined) => info.variants.findIndex((item) => item.id === id)
  return MINIMAL_REASONING_VARIANTS.find((id) => rank(id) !== -1 && (id !== "low" || rank(id) < rank(effective)))
}

export const node = makeLocationNode({
  service: Service,
  layer,
  deps: [
    Agent.node,
    BlobStore.node,
    CodeModeAgents.node,
    CodeModeApi.node,
    Config.node,
    Model.node,
    Database.node,
    Environment.node,
    FileAccess.node,
    FileMutation.node,
    FileWrite.node,
    Flag.node,
    InstructionBuiltIns.node,
    InstructionDiscovery.node,
    InstructionEntry.node,
    Location.node,
    MachineInstructions.node,
    Environments.node,
    McpInstructions.node,
    McpTool.node,
    ReferenceInstructions.node,
    SessionCwdInstructions.node,
    SessionRunnerModel.node,
    SessionModelRequest.node,
    SessionStore.node,
    SkillInstructions.node,
    ThinkingSignature.node,
    Tool.node,
    WebSearch.node,
  ],
})
