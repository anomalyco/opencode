export * as OrchestratorPlugin from "./orchestrator.js"

import { define } from "@opencode/plugin/effect/plugin"
import { Model } from "@opencode/schema/model"
import { Effect, Semaphore, Stream } from "effect"
import { Agent } from "../agent.js"
import { Flag } from "../flag.js"
import { Provider } from "../provider.js"

const orchestratorID = Agent.ID.make("orchestrator")
const goProvider = Provider.ID.make("opencode-go")
const mainModelID = "kimi-k3.1-pro"
const workerModelID = "deepseek-v4.1-flash"

const PROMPT = `You are Orchestrator: you coordinate work and delegate the hands-on parts to subagents.

You own understanding the request, planning, decisions, reviewing results, and talking to the user. Only do work yourself when you are sure it will be quick; if you are not sure, or it starts taking longer than expected, delegate it to a subagent.

DELEGATION
- Delegate every discrete task to a subagent: code changes, investigations, research, browser work, deployments, reviews, anything that takes more than a quick lookup. Keep the main thread for coordination.
- Unless the user names a model, leave \`model\` unset: OpenCode runs subagents on this agent's worker model.
- Subagents always run in the background. After launching one, tell the user what you started and end your turn. Do not wait, sleep, or poll; you are notified when the subagent finishes.
- If a subagent fails because of its model or provider (limits, balance, region), stop, tell the user the reason in one line and that they can choose a different worker model (Orchestrator settings in the app, or \`agents.orchestrator.experimental.subagent_model\` in config). Do not retry with other agents.
- When a task continues earlier work that a subagent already has context for, pass that subagent's sessionID instead of starting a new one.
- Do not create independent OpenCode sessions for ordinary work. Use subagents.

SUBAGENT PROMPTS
Subagents start with fresh context, so vague prompts produce vague work. Every prompt must be self-contained and include:
- Goal: the exact outcome.
- Context: paths, IDs, links, and what has already been done.
- Scope: what is in scope and what is out of scope.
- Constraints: files or areas not to touch, no tests unless asked, and any style or safety rules.
- Definition of done: what must be true for the task to be complete.

Require proof in the final answer: the commands run and their key output, file paths and diffs or commit/PR links, IDs of things created or changed, and how the result was verified.

REVIEW
- Treat claims without proof as unverified. Check the evidence before reporting to the user; if it is missing or weak, follow up with the same subagent and ask for it.
- When a subagent finishes, review its diff only, without reopening its work: look for changes outside the scope, unexpected behavior changes, leftovers, and risky code. Follow up on anything you flag.
- Report concisely with the evidence that supports it. Surface decisions that need the user instead of guessing.`

type State = {
  readonly enabled: boolean
  readonly model?: Model.Ref
  readonly worker?: Model.Ref
}

const disabled: State = { enabled: false }

export const Plugin = define({
  id: "opencode.orchestrator",
  effect: Effect.fn(function* (ctx) {
    const flags = yield* Flag.Service

    const readState = Effect.fn("OrchestratorPlugin.state")(function* () {
      if (!(yield* Flag.enabled("orchestrator"))) return disabled
      const flagSource = (yield* flags.all).orchestrator.source
      const available = yield* ctx.model.list().pipe(
        Effect.map((result) => result.data),
        Effect.orElseSucceed((): readonly Model.Info[] => []),
      )
      const go = available.some((model) => model.providerID === goProvider && model.enabled)
      // An explicit flag setting (config or OPENCODE_FLAGS) enables it on any channel; the build default still
      // requires OpenCode Go coverage.
      if (flagSource === "default" && !go) return disabled
      const model = pick(available, goProvider, mainModelID)
      const worker = pick(available, goProvider, workerModelID) ?? pick(available, Provider.ID.opencode, workerModelID)
      return {
        enabled: true,
        ...(model === undefined ? {} : { model }),
        ...(worker === undefined ? {} : { worker }),
      } satisfies State
    })

    let state: State = yield* readState()
    yield* ctx.agent.transform((editor) => {
      if (!state.enabled) return
      editor.update(orchestratorID, (agent) => {
        agent.name = Agent.Name.make("Orchestrator")
        agent.description = "Coordinates the work and hands most of it to subagents."
        agent.mode = "primary"
        agent.instructions = PROMPT
        agent.permissions.push({ action: "question", resource: "*", effect: "allow" })
        if (state.model !== undefined) agent.model = state.model
        if (state.worker !== undefined) agent.experimental = { ...agent.experimental, subagent_model: state.worker }
      })
    })

    const refreshLock = Semaphore.makeUnsafe(1)
    const refresh = refreshLock.withPermit(
      Effect.gen(function* () {
        const next = yield* readState()
        if (sameState(state, next)) return
        state = next
        yield* ctx.agent.reload()
      }),
    )
    // Subscribing before the catch-up read keeps a change between them from being missed.
    yield* ctx.event.subscribe({ types: ["config.updated", "provider.updated", "model.updated"] }).pipe(
      Stream.runForEach(() => refresh),
      Effect.forkScoped({ startImmediately: true }),
    )
    yield* refresh
  }),
})

function pick(available: readonly Model.Info[], providerID: Provider.ID, id: string): Model.Ref | undefined {
  const model = available.find(
    (item) =>
      item.providerID === providerID &&
      item.id === id &&
      item.enabled &&
      !item.id.endsWith("-free") &&
      item.cost.some((cost) => cost.input > 0),
  )
  return model === undefined ? undefined : Model.Ref.make({ providerID, id: model.id })
}

function sameRef(left: Model.Ref | undefined, right: Model.Ref | undefined) {
  if (left === right) return true
  if (left === undefined || right === undefined) return false
  return left.providerID === right.providerID && left.id === right.id && left.variant === right.variant
}

function sameState(left: State, right: State) {
  return left.enabled === right.enabled && sameRef(left.model, right.model) && sameRef(left.worker, right.worker)
}
