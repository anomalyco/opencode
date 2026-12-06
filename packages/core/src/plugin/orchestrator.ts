export * as OrchestratorPlugin from "./orchestrator.js"

import { define } from "@opencode/plugin/effect/plugin"
import { Effect } from "effect"
import { Flag } from "../flag.js"
import { AgentPlugin } from "./agent.js"
import { AuditorAgent } from "./orchestrator/auditor.js"
import { EnvBuilderAgent } from "./orchestrator/env-builder.js"
import { OrchestratorAgent } from "./orchestrator/orchestrator.js"
import { PatcherAgent } from "./orchestrator/patcher.js"

export { id } from "./orchestrator/orchestrator.js"
const workers = [AuditorAgent, PatcherAgent, EnvBuilderAgent]
export const workerIDs: ReadonlySet<string> = new Set(workers.map((worker) => worker.id))
const helpers = ["general", "explore"]

export const Plugin = define({
  id: "opencode.orchestrator",
  effect: Effect.fn(function* (ctx) {
    const flags = yield* Flag.Service
    if (!(yield* flags.enabled("orchestrator"))) return

    yield* ctx.agent.transform((editor) => {
      editor.update(OrchestratorAgent.id, (item) => {
        AgentPlugin.configureBuild(item)
        OrchestratorAgent.configure(item)
      })

      for (const worker of workers) {
        editor.update(worker.id, (item) => {
          AgentPlugin.configureBuild(item)
          item.mode = "subagent"
          item.hidden = true
          item.description = "Build agent that handles delegated tasks from Orchestrator."
          item.instructions =
            "Use the same coding tools as Build to complete your assigned task. When delegation is needed, use general for code work or explore for codebase research. Report your results to your parent session."
          item.permissions.push(
            { action: "subagent", resource: "*", effect: "deny" },
            ...helpers.map((resource) => ({ action: "subagent", resource, effect: "allow" as const })),
          )
          worker.configure(item)
        })
      }
    })

    yield* ctx.permission.hook("evaluate", (event) =>
      Effect.sync(() => {
        if (event.action !== "subagent" || event.agent === OrchestratorAgent.id) return
        if (!event.resources.some((resource) => workerIDs.has(resource))) return
        event.effect = "deny"
        event.message = "Only Orchestrator can delegate to Auditor, Patcher, and Env Builder."
      }),
    )
  }),
})
