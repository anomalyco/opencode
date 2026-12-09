export * as OrchestratorPlugin from "./orchestrator.js"

import { define } from "@opencode/plugin/effect/plugin"
import { Effect } from "effect"
import { AgentPlugin } from "./agent.js"
import { AuditorAgent } from "./backport/auditor.js"
import { EnvBuilderAgent } from "./backport/env-builder.js"
import { OrchestratorAgent } from "./backport/orchestrator.js"
import { PatcherAgent } from "./backport/patcher.js"

export { id } from "./backport/orchestrator.js"
const workers = [AuditorAgent, PatcherAgent, EnvBuilderAgent]
/** Identify the dedicated backport workers protected by the delegation permission hook. */
export const workerIDs: ReadonlySet<string> = new Set(workers.map((worker) => worker.id))

/** Register Orchestrator and its three workers, and enforce their delegation boundaries. */
export const Plugin = define({
  id: "opencode.orchestrator",
  /** Install agent configuration and the permission hook for this plugin's lifetime. */
  effect: Effect.fn(function* (ctx) {
    yield* ctx.agent.transform((editor) => {
      // Orchestrator keeps Build's baseline configuration and gains backport coordination instructions.
      editor.update(OrchestratorAgent.id, (item) => {
        AgentPlugin.configureBuild(item)
        OrchestratorAgent.configure(item)
      })

      // Workers inherit the same baseline, stay hidden from normal selection, and cannot delegate further.
      for (const worker of workers) {
        editor.update(worker.id, (item) => {
          AgentPlugin.configureBuild(item)
          item.mode = "subagent"
          item.hidden = true
          item.permissions.push({ action: "subagent", resource: "*", effect: "deny" })
          worker.configure(item)
        })
      }
    })

    // Hidden agents can still be named explicitly, so enforce Orchestrator-only delegation at permission evaluation.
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
