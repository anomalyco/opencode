export * as SessionContext from "./context.js"

import { Model } from "../model.js"
import { Permission } from "../permission.js"
import { Context, Effect, Layer } from "effect"
import { Agent } from "../agent.js"
import type { SessionRequestKind } from "@opencode/plugin/effect/session"
import { CodeModeAgents } from "../codemode/agents.js"
import { CodeModeApi } from "../codemode/api.js"
import { CodeModeInstructions } from "../codemode/instructions.js"
import { CodeModeRepl } from "../codemode/repl.js"
import { CodeModeTool } from "../codemode/tool.js"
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

/**
 * Canonical render order for built-in instruction sources, ordered from most to least shared across
 * sessions so the baseline stays a reusable prompt-cache prefix. Dynamic `api/*` entries render
 * immediately before `core/agent`, which changes whenever the user switches agents.
 */
export const INSTRUCTION_SOURCE_ORDER = [
  "core/codemode",
  "core/codemode-agents",
  "core/mcp-guidance",
  "core/reference-guidance",
  "core/skill-guidance",
  "core/machines/v2",
  "core/instructions",
  "core/date",
  "core/environment",
  "core/cwd-instructions",
  "core/agent",
] as const

export type InstructionSourceKey = (typeof INSTRUCTION_SOURCE_ORDER)[number]

const INSTRUCTION_SOURCE_RANK = new Map<string, number>(INSTRUCTION_SOURCE_ORDER.map((key, index) => [key, index]))

/** Returns the render rank for an instruction source key; dynamic/unknown keys sort just before `core/agent`. */
export const instructionSourceRank = (key: string) => {
  if (key === "core/agent") return INSTRUCTION_SOURCE_ORDER.length
  return INSTRUCTION_SOURCE_RANK.get(key) ?? INSTRUCTION_SOURCE_ORDER.length - 1
}

const orderInstructionSources = (
  sources: Record<Exclude<InstructionSourceKey, "core/date" | "core/environment">, Instructions.List> & {
    readonly builtins: Instructions.List
  },
  entries: Instructions.List,
): Instructions.List =>
  Instructions.combine([...Object.values(sources), entries]).toSorted(
    (a, b) => instructionSourceRank(a.key) - instructionSourceRank(b.key),
  )

export interface Selection {
  readonly session: SessionSchema.Info
  readonly agent: Agent.Selection & { readonly info: Agent.Info }
  readonly instructions: Instructions.List
  readonly tools: Tool.Snapshot
  readonly replModeKey?: string
}

export interface Loaded {
  readonly session: SessionSchema.Info
  readonly agent: Agent.Selection & { readonly info: Agent.Info }
  readonly model: SessionRunnerModel.Resolved
  readonly initial: ReadonlyArray<Instructions.Rendered>
  readonly messages: ReadonlyArray<SessionMessage.Info>
  readonly tools: Tool.Snapshot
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
  /** Resolves the model and active history for that selection. */
  readonly load: (selection: Selection) => Effect.Effect<Loaded, SessionRunnerModel.Error>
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
      const primary = yield* resolveModel(session, { kind: "title", agent: agent.id }).pipe(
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

    const select = Effect.fn("SessionContext.select")(function* (sessionID: SessionSchema.ID) {
      const session = yield* store.get(sessionID)
      if (!session) return yield* Effect.die(new Error(`Session not found: ${sessionID}`))
      if (session.location.directory !== location.directory || session.location.workspaceID !== location.workspaceID)
        return yield* Effect.interrupt

      yield* mcpTools.flush
      const agent = yield* agents.select(session.agent)
      if (!agent.info) return yield* new AgentNotFoundError({ sessionID: session.id, agent: session.agent ?? agent.id })
      // Session permissions narrow discovery the same way they narrow the tool snapshot.
      const policy = Permission.Policy.fromRules(agent.info.permissions, session.permissions ?? [])
      const [selected, hasWebSearch, fullCodeMode, replFlag, opencodeApi, agentsFlag, agentsImplementation] =
        yield* Effect.all(
          [
            models.select(session, model.available).pipe(Effect.orElseSucceed(() => undefined)),
            websearch.available(),
            flags.enabled("full_codemode"),
            flags.enabled("codemode_repl"),
            flags.enabled("opencode_api"),
            flags.enabled("codemode_agents"),
            agentRunner.current,
          ],
          { concurrency: "unbounded" },
        )
      // The flag alone isn't enough: the plugin that runs agent() and llm() registers only if it was on at startup.
      const codeModeAgents = agentsFlag && agentsImplementation !== undefined
      const fallbackRef = session.model ?? agent.info.model
      const policyModel = selected?.info ?? (fallbackRef && Model.Info.default(fallbackRef.providerID, fallbackRef.id))
      const full = fullCodeMode && Tool.codeModeAvailable(policy)
      const mode = {
        full,
        agents: codeModeAgents,
        ...(full && replFlag ? { repl: true, ...(session.parentID !== undefined ? { subagent: true } : {}) } : {}),
      }
      const tools = yield* registry.snapshot(policy, {
        mode,
        services,
        // `opencode://` reaches this server's own API, which a confined workspace environment must not.
        api: Context.make(
          CodeModeApi.Service,
          environment.id === Environment.localID ? (opencodeApi ? api : CodeModeApi.disabled) : CodeModeApi.unavailable,
        ).pipe(Context.add(Location.Service, location)),
        agents: agentRunner,
        // An agent that can't run `execute` (such as explore) keeps every tool direct, so give it the flag-off policy.
        tools: modelTools({ model: policyModel, websearch: hasWebSearch, fullCodeMode: mode.full }),
      })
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
        agent: { ...agent, info: agent.info },
        instructions: orderInstructionSources(
          {
            "core/codemode": CodeModeInstructions.make(tools.codeModeCatalog),
            "core/codemode-agents": CodeModeAgents.instructions(
              codeModeAgents && tools.codeModeCatalog !== undefined,
              !Permission.Policy.isActionDenied(policy, "subagent"),
            ),
            "core/mcp-guidance": loaded.mcp,
            "core/reference-guidance": loaded.references,
            "core/skill-guidance": loaded.skills,
            "core/machines/v2": loaded.machines,
            "core/instructions": loaded.discovery,
            builtins: loaded.builtins,
            "core/cwd-instructions": loaded.cwd,
            "core/agent": AgentInstructions.make(agent.info),
          },
          loaded.entries,
        ),
        tools,
        ...(mode.repl === true ? { replModeKey: CodeModeRepl.modeKey(mode.agents) } : {}),
      }
    })

    const load = Effect.fn("SessionContext.load")(function* (selection: Selection) {
      const model = yield* resolveModel(selection.session, { kind: "primary", agent: selection.agent.id })
      const history = yield* SessionHistory.entriesForRunner(
        db,
        selection.session.id,
        selection.instructions,
        model.ref,
      )
      return {
        session: selection.session,
        agent: selection.agent,
        model,
        initial: history.initial,
        messages: history.entries.map((entry) => entry.message),
        tools: selection.tools,
      }
    })

    return Service.of({ select, load, resolveModel, selectTitle, request })
  }),
)

/** Variant IDs that minimize reasoning output, in preference order. */
const MINIMAL_REASONING_VARIANTS = ["none", "minimal", "low"].map((id) => Model.VariantID.make(id))

const minimalVariant = (info: Model.Info) =>
  MINIMAL_REASONING_VARIANTS.find((id) => info.variants.some((item) => item.id === id))

/**
 * `none` and `minimal` always reduce reasoning. `low` can enable reasoning on a model whose default
 * does not reason, so it is only used when it ranks below the variant the session selected.
 */
const lowerVariant = (info: Model.Info, selected: Model.VariantID | undefined) => {
  const rank = (id: Model.VariantID | undefined) => info.variants.findIndex((item) => item.id === id)
  return MINIMAL_REASONING_VARIANTS.find((id) => rank(id) !== -1 && (id !== "low" || rank(id) < rank(selected)))
}

export const node = makeLocationNode({
  service: Service,
  layer,
  deps: [
    Agent.node,
    CodeModeAgents.node,
    CodeModeApi.node,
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
